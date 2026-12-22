// setup -- what a project needs on this machine, set up here before its first job
//
//   ensure(..)             the project's [setup] (JobSpec::setup), run once before a job's command
//   path(cache, tools)     the PATH of a job: this machine's own, and what lies in the tools' cache
//   resolve(word, ..)      the program a job's first word stands for, looked for in the same places
//   cut_off(job folder)    a worker that starts: was a job's setup cut off here?
//
// The setup is a script of the project's, and it runs as a job does (job.rs): in a host process
// of its own, on the job's processors, as the same user, held to the same folders and limits,
// its output in the job's log.  It is no installer with rights of its own: what it brings goes
// into the tools' cache -- $BB_CACHE/bin, and what CARGO_HOME, RUSTUP_HOME, npm's and pip's
// variables name -- or into the project's copy, and it goes with them.
//
// Once: a file in the project's copy (SLOT/setup.json) and one in the tools' cache
// (setup/<project>.json) say that this very setup ran.  Both have to be there, so `bb clean`,
// a tools' cache that was removed and a changed [setup] make it run again.  Another slot of the
// project takes the word of the first -- or, where the setup has a `check`, asks that: a setup
// that brings something into the project's folder names it there, and it is made for each slot.
//
// One setup at a time in a place: they all write into its one tools' cache, and jobs of a
// project that arrive together (in two slots) wait for the first one's.  A light job starts
// none and waits for none: it is the one that is to be answered now.
//
// Whose tools a job finds.  This machine's own PATH comes first and the cache's folders after
// it: a machine that has its tools goes on using them.  Only for a project whose setup had to
// run here $BB_CACHE/bin comes first -- it brought what this machine had not, or had in another
// version -- and cargo's folder only where the setup brought a Rust.  RUSTUP_HOME is this
// machine's own where it has one, else it lies in the cache (job.rs, tool_env); a setup that
// puts a rustup into $BB_CACHE/rustup all the same has it for its project's jobs (Tools::rust).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::Ordering::Relaxed;

use agent_core::record;
use bb_core::j::{self, Json};
use bb_core::proto::{self, Done, EnvVar, JobSpec, Setup, Workspace};
use bb_core::util::{below, dur_text, now, put_file, tick_ms};
use plat::sync::Mutex;

use crate::config::{self, Place};
use crate::engine::{Running, Worker};
use crate::host::{self, HostSpec};
use crate::job::{self, Emitter, Flow, LogBuf, RunInfo};

/// where a job finds what a setup brought
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Tools {
    /// its project's setup ran here: <cache>/bin comes before this machine's own PATH
    pub first: bool,
    /// ... and brought a Rust (<cache>/rustup): so does <cache>/cargo/bin
    pub rust: bool,
}

record! {
    /// that a project was set up: in its copy and in the tools' cache
    pub struct Record {
        /// which setup it was (key_of)
        pub key: String,
        /// it ran (false: its check said that this machine has it all)
        pub ran: bool,
        pub rust: bool,
        pub time: i64,
    }
}

/// what came of ensure()
pub enum Ready {
    /// the job's command can start; the job's log holds so much already (written, sent)
    Yes(Tools, (u64, u64)),
    /// the job is over before its command ran: Done says how
    Over,
    /// the worker starts again in the middle of it: the next one begins anew
    HandedOver,
}

/// the places a setup runs in right now
static GOING: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// one setup at a time in a place, for as long as this lives
struct Turn(String);

impl Turn {
    fn take(root: &str) -> Option<Turn> {
        let mut g = GOING.lock();
        if g.iter().any(|r| r == root) {
            return None;
        }
        g.push(String::from(root));
        Some(Turn(String::from(root)))
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        GOING.lock().retain(|r| *r != self.0);
    }
}

/// names a setup by what it does (its time limit is not part of that)
fn key_of(s: &Setup) -> String {
    let mut text = Vec::new();
    for part in [&s.shell, &s.script, &s.check] {
        text.extend_from_slice(&(part.len() as u64).to_le_bytes());
        text.extend_from_slice(part.as_bytes());
    }
    crypto::blake3::hash(&text)[..16].iter().map(|b| format!("{:02x}", b)).collect()
}

fn in_slot(root: &str, spec: &JobSpec, slot: &str) -> String {
    plat::fs::join(&config::ws_dir(root, &spec.project_id, slot), "setup.json")
}

fn in_cache(cache: &str, spec: &JobSpec) -> String {
    below(cache, &format!("setup/{}.json", spec.project_id))
}

/// The last setup of the project in this tools' cache -- its key says whether it is the one
/// asked for now -> that record, and where jobs find what it brought.
fn made(cache: &str, spec: &JobSpec) -> (Record, Tools) {
    let r = j::load::<Record>(&in_cache(cache, spec)).unwrap_or_default();
    let tools = Tools { first: r.ran, rust: r.rust };
    (r, tools)
}

/// whether a slot of the project holds what the setup made there
fn holds(root: &str, spec: &JobSpec, slot: &str, key: &str) -> bool {
    j::load::<Record>(&in_slot(root, spec, slot)).is_some_and(|r| r.key == key)
}

/// The Rust in the cache as it is now: a rustup that installs or updates one changes this
/// (its own program is written anew each time, also where the toolchain was there already).
fn rust_state(cache: &str) -> [i64; 3] {
    ["rustup/toolchains", "rustup/settings.toml", if cfg!(windows) { "cargo/bin/rustup.exe" } else { "cargo/bin/rustup" }].map(|p| plat::fs::stat(&below(cache, p)).map_or(0, |m| m.mtime_ns))
}

/// The cache's folders with programs -> those before this machine's own PATH, those after it:
/// what a setup puts there itself, and cargo's (CARGO_HOME/bin).
fn bins(cache: &str, tools: Tools) -> (Vec<String>, Vec<String>) {
    let all = [(plat::fs::join(cache, "bin"), tools.first), (below(cache, "cargo/bin"), tools.rust)];
    let of = |before: bool| all.iter().filter(|(_, b)| *b == before).map(|(d, _)| d.clone()).collect();
    (of(true), of(false))
}

/// The PATH of a job: this machine's own between the cache's folders.
pub fn path(cache: &str, tools: Tools) -> String {
    let own = plat::env("PATH").filter(|p| !p.is_empty()).unwrap_or_else(|| String::from(if cfg!(windows) { "" } else { "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin" }));
    let (mut all, after) = bins(cache, tools);
    if !own.is_empty() {
        all.push(own);
    }
    all.extend(after);
    all.join(if cfg!(windows) { ";" } else { ":" })
}

/// The file a command's first word stands for (bb_exec::resolve), looked for where path() has it.
pub fn resolve(word: &str, cwd: &str, cache: &str, tools: Tools) -> Option<String> {
    let brought = |dirs: &[String]| {
        if word.contains(['/', '\\']) {
            return None;
        }
        // (Windows starts these only: beside a tool.cmd there is often a script "tool" for a shell)
        let named = [".exe", ".cmd", ".bat"].iter().any(|e| word.to_ascii_lowercase().ends_with(e));
        let ends: &[&str] = if cfg!(windows) && !named { &[".exe", ".cmd", ".bat"] } else { &[""] };
        dirs.iter().flat_map(|d| ends.iter().map(move |e| plat::fs::join(d, &format!("{}{}", word, e)))).find(|p| plat::file_exists(p) == 1 && (cfg!(windows) || plat::fs::stat(p).is_some_and(|m| m.mode & 0o111 != 0)))
    };
    let (before, after) = bins(cache, tools);
    brought(&before).or_else(|| bb_exec::resolve(word, cwd)).or_else(|| brought(&after))
}

/// what a step of a setup needs to know of its job
pub struct At<'a> {
    pub w: &'a Worker,
    pub r: &'a Running,
    pub em: &'a Emitter,
    /// the job's folder, the place and the workspace in it, the project's files, the tools' cache
    pub jd: &'a str,
    pub place: &'a Place,
    pub wsd: &'a str,
    pub tree: &'a str,
    pub cache: &'a str,
    /// the variables of the job's command but the job's own (JobSpec::env) and PATH
    pub env: &'a [(String, Option<String>)],
    pub low_priority: bool,
    /// the folders it may write to (HostSpec::writable; none: anywhere), but for the step's own
    pub writable: &'a [String],
}

/// Set the project up here unless that was done, and say where its jobs find what it brought.
/// Err: it went wrong, and the job does not run.
pub fn ensure(at: &At, done: &mut Done) -> Result<Ready, String> {
    let (spec, root) = (&at.r.spec, at.place.root.as_str());
    let setup = &spec.setup;
    let nothing_said = (0, 0);
    if setup.script.is_empty() {
        return Ok(Ready::Yes(Tools::default(), nothing_said));
    }
    let key = key_of(setup);
    let (before, tools) = made(at.cache, spec);
    if spec.light || before.key == key && holds(root, spec, &spec.slot, &key) {
        return Ok(Ready::Yes(tools, nothing_said));
    }
    // from here on until the end the job's folder says so: a worker that is ended hard in the
    // middle leaves the word to the next one (cut_off)
    let dir = plat::fs::join(at.jd, "setup");
    put_file(&plat::fs::join(&dir, "going"), b"1");
    let r = in_turn(at, &dir, &key, done);
    if !matches!(r, Ok(Ready::HandedOver)) {
        plat::delete(&plat::fs::join(&dir, "going"));
        bb_core::util::remove_tree(&dir);
    }
    r
}

/// wait until nothing else is set up in this place, then set the project up
fn in_turn(at: &At, dir: &str, key: &str, done: &mut Done) -> Result<Ready, String> {
    let mut told = false;
    let _turn = loop {
        if let Some(t) = Turn::take(&at.place.root) {
            break t;
        }
        if !core::mem::replace(&mut told, true) {
            job::set_state(at.w, at.r, at.em, proto::ST_SETUP, String::from("waits: something is being set up for another job right now"));
        }
        if at.r.cancel.load(Relaxed) || at.w.stopping() {
            done.state = String::from(proto::ST_CANCELLED);
            done.error = String::from(if at.w.stopping() { "the worker was stopped" } else { "cancelled" });
            return Ok(Ready::Over);
        }
        plat::sleep_ms(200);
    };
    set_up(at, dir, key, done)
}

fn set_up(at: &At, dir: &str, key: &str, done: &mut Done) -> Result<Ready, String> {
    let (spec, root) = (&at.r.spec, at.place.root.as_str());
    let setup = &spec.setup;
    let (before, tools) = made(at.cache, spec);
    let keep = |tools: Tools| -> Result<(), String> {
        let text = j::pretty(&Record { key: String::from(key), ran: tools.first, rust: tools.rust, time: now() }.to_json());
        for p in [in_cache(at.cache, spec), in_slot(root, spec, &spec.slot)] {
            if !put_file(&p, text.as_bytes()) {
                return Err(format!("the project is set up here, but {} cannot be written", p));
            }
        }
        Ok(())
    };
    // done for another slot of the project, whose copy is still there
    let mut there = before.key == key && config::workspaces_in(root).iter().any(|x| x.project_id == spec.project_id && holds(root, spec, &x.slot, key));
    plat::mkdir(&plat::fs::join(at.cache, "bin"));
    // (the check says whether this machine has it all by itself.  Where an earlier setup of the
    // project had to run, a changed one does as well: the check may only know the old needs)
    if !setup.check.is_empty() && (before.key == key || !before.ran) {
        job::set_state(at.w, at.r, at.em, proto::ST_SETUP, String::from("looks whether it is there already"));
        match step(at, &plat::fs::join(dir, "1"), &setup.check, proto::SETUP_CHECK_SECS, tools, LogBuf::mute())? {
            (Flow::HandedOver, ..) => return Ok(Ready::HandedOver),
            (_, d, _) if d.state == proto::ST_CANCELLED => {
                (done.state, done.error) = (d.state, d.error);
                return Ok(Ready::Over);
            }
            (_, d, _) => there = d.state == proto::ST_DONE,
        }
    }
    if there {
        keep(tools)?;
        return Ok(Ready::Yes(tools, (0, 0)));
    }

    if let Some(why) = job::nearly_full(at.place, at.wsd) {
        return Err(why);
    }
    let line: String = setup.script.lines().next().unwrap_or("").chars().take(200).collect();
    plat::log_info("job", &format!("{}: sets \"{}\" up before its first job here: {}", spec.id, spec.project, line));
    job::set_state(at.w, at.r, at.em, proto::ST_SETUP, line.clone());
    let mut log = LogBuf::new(at.jd, Emitter::new(at.w, &spec.main, &spec.id));
    log.push(true, format!("[build balancer] sets the project up, once on this machine: {}\n", line).as_bytes());
    let (t0, rust) = (tick_ms(), rust_state(at.cache));
    let limit = if setup.timeout == 0 { proto::SETUP_SECS } else { setup.timeout };
    let (flow, d, said) = step(at, &plat::fs::join(dir, "2"), &setup.script, limit, tools, log)?;
    if flow == Flow::HandedOver {
        return Ok(Ready::HandedOver);
    }
    plat::log_info("job", &format!("{}: the setup of \"{}\" ends: {} (exit {}){}", spec.id, spec.project, d.state, d.exit, if d.error.is_empty() { String::new() } else { format!(" -- {}", d.error) }));
    match d.state.as_str() {
        proto::ST_DONE => {}
        proto::ST_FAILED => {
            return Err(format!(
                "the project's setup failed on this machine (exit code {}), so the job did not run; what it said is in the job's log{}",
                d.exit,
                if setup.check.is_empty() { ".  Does this machine have what the project needs already?  Then a  check = COMMAND  in [setup] that ends with 0 there passes the setup over" } else { "" }
            ));
        }
        proto::ST_ERROR => return Err(format!("the project's setup did not end well, so the job did not run: {}", d.error)),
        // (a limit, or cancelled: the job ends as it would have in its command)
        _ => {
            done.error = if d.state == proto::ST_KILLED { format!("the project's setup was stopped, so the job did not run: {}", d.error) } else { d.error };
            done.state = d.state;
            return Ok(Ready::Over);
        }
    }
    let rust = rust != rust_state(at.cache) && plat::file_exists(&plat::fs::join(at.cache, "rustup")) == 2;
    let tools = Tools { first: true, rust: tools.rust || rust };
    if !setup.check.is_empty() {
        match step(at, &plat::fs::join(dir, "3"), &setup.check, proto::SETUP_CHECK_SECS, tools, LogBuf::mute())? {
            (Flow::HandedOver, ..) => return Ok(Ready::HandedOver),
            (_, d, _) if d.state == proto::ST_CANCELLED => {
                (done.state, done.error) = (d.state, d.error);
                return Ok(Ready::Over);
            }
            (_, d, _) if d.state != proto::ST_DONE && d.state != proto::ST_FAILED => {
                return Err(format!("the project's setup ran, but its check did not come to an end, so the job did not run: {}", d.error));
            }
            (_, d, _) if d.state != proto::ST_DONE => {
                return Err(format!("the project's setup ended without an error, but its check still does not find what it was to bring ({}), so the job did not run.  Programs belong into $BB_CACHE/bin", setup.check.lines().next().unwrap_or("")));
            }
            _ => {}
        }
    }
    keep(tools)?;
    // (what it brought counts from now on, not only from the end of the job)
    config::save_workspace(root, &Workspace { project_id: String::from(config::TOOL_CACHE), project: String::from(config::TOOL_CACHE_NAME), slot: String::from(config::TOOL_CACHE_SLOT), bytes: bb_core::util::tree_size(at.cache, u64::MAX), used: now() });
    let mut log = LogBuf::resume(at.jd, Emitter::new(at.w, &spec.main, &spec.id), said.0, said.1);
    log.push(true, format!("[build balancer] the project is set up here ({})\n", dur_text(tick_ms().saturating_sub(t0))).as_bytes());
    log.finish();
    Ok(Ready::Yes(tools, log.lens()))
}

/// Run one script of the setup to its end, as the job's command would run -> how it ended, and
/// how much of the job's log there is then (written, sent).  `dir`: a folder of this step's own,
/// and the only one of the job's it may write to: what a step leaves running must not reach the
/// files that tell the host of the next one, or of the job, what to start and where it may write.
fn step(at: &At, dir: &str, text: &str, limit: u64, tools: Tools, mut log: LogBuf) -> Result<(Flow, Done, (u64, u64)), String> {
    let r = at.r;
    let command = bb_exec::script(dir, &r.spec.setup.shell, text)
        .and_then(|(word, args)| resolve(&word, at.tree, at.cache, tools).map(|p| (p, args)).ok_or_else(|| format!("its shell {} is not on this worker", word)));
    let mut env: Vec<EnvVar> = at.env.iter().filter_map(|(k, v)| v.as_ref().map(|v| EnvVar { name: k.clone(), value: v.clone() })).collect();
    env.extend(variables(at.cache, tools).into_iter().map(|(name, value)| EnvVar { name, value }));
    let mut info = RunInfo { cpu: r.cpu, mask: r.mask, ram: r.ram, started: now(), deadline: now() + limit as i64, limit, held: !at.writable.is_empty(), ..RunInfo::default() };
    let mut writable = at.writable.to_vec();
    if !writable.is_empty() {
        writable.push(String::from(dir));
    }
    let started = command.and_then(|(program, args)| {
        let host_spec = HostSpec { program, args, cwd: String::from(at.tree), env, affinity: r.mask, low_priority: at.low_priority, writable };
        job::start_host(at.w, r, dir, &host_spec)
    });
    let h = match started {
        Ok(h) => h,
        Err(e) => {
            log.finish();
            return Err(format!("the project's setup could not start, so the job did not run: {}", e));
        }
    };
    let mut d = Done { exit: -1, ..Done::default() };
    let flow = job::watch(at.w, r, dir, at.place, at.wsd, &mut d, &mut info, &h, log);
    Ok((flow, d, (info.out_len, info.relayed)))
}

/// the variables that lead a job to what a setup brought
pub fn variables(cache: &str, tools: Tools) -> Vec<(String, String)> {
    let mut v = alloc::vec![(String::from("PATH"), path(cache, tools))];
    if tools.rust {
        v.push((String::from("RUSTUP_HOME"), plat::fs::join(cache, "rustup")));
    }
    v
}

/// What is added where a job's program is not there: a light job does not wait for a setup.
pub fn not_yet(spec: &JobSpec, tools: Tools) -> &'static str {
    if spec.light && !spec.setup.script.is_empty() && !tools.first { ".  The project's setup did not run here yet, and a light job starts none: the first ordinary job does" } else { "" }
}

/// A worker that starts looks at a job that had its processors and no command yet: true when
/// it was being set up.  What the setup left running is ended, so that it can begin anew -- and
/// with it the job, from its place in the queue.
pub fn cut_off(jd: &str) -> bool {
    let dir = plat::fs::join(jd, "setup");
    if plat::file_exists(&plat::fs::join(&dir, "going")) != 1 {
        return false;
    }
    let end = tick_ms() + 15_000;
    for step in steps(jd) {
        let alive = |name: &str| host::read_id(&step, name).filter(|(pid, start)| bb_exec::sys::alive(*pid, *start));
        put_file(&host::path(&step, "stop"), b"1");
        while alive("host.pid").is_some() {
            if tick_ms() > end {
                // (it does not end: a second one beside it would write the same files)
                return false;
            }
            plat::sleep_ms(50);
        }
        if let Some((pid, _)) = alive("child.pid") {
            bb_exec::sys::kill_group(pid);
        }
    }
    bb_core::util::remove_tree(&dir);
    true
}

/// the folders of a job's setup steps, each with the files of its host (host.rs)
pub fn steps(jd: &str) -> Vec<String> {
    let dir = plat::fs::join(jd, "setup");
    plat::fs::read_dir(&dir).unwrap_or_default().iter().map(|e| plat::fs::join(&dir, &e.name)).filter(|p| plat::file_exists(p) == 2).collect()
}
